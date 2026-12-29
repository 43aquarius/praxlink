package com.forgedock.node.pairing

import android.Manifest
import android.annotation.SuppressLint
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.Image
import android.media.ImageReader
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Size
import android.view.Surface
import android.view.TextureView
import android.widget.Button
import android.widget.EditText
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import com.forgedock.node.R
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.util.EnumMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs

class QrPairActivity : AppCompatActivity() {

    companion object {
        const val EXTRA_QR_TEXT = "extra_qr_text"
    }

    private lateinit var tvPreview: TextureView
    private lateinit var tvStatus: TextView

    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var previewSize: Size = Size(1280, 720)
    private var sensorOrientation: Int = 90

    private val qrReader = QRCodeReader()
    private val decodeHints: Map<DecodeHintType, Any> = EnumMap<DecodeHintType, Any>(DecodeHintType::class.java).apply {
        put(DecodeHintType.POSSIBLE_FORMATS, listOf(BarcodeFormat.QR_CODE))
        put(DecodeHintType.CHARACTER_SET, "UTF-8")
        put(DecodeHintType.TRY_HARDER, true)
    }

    private val decodedOnce = AtomicBoolean(false)
    private var lastDecodeAttemptMs: Long = 0L
    private var yBuffer: ByteArray = ByteArray(0)

    private val permLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) {
            tvStatus.text = getString(R.string.qr_scan_hint)
            tryOpenCamera()
        } else {
            tvStatus.text = getString(R.string.qr_camera_denied)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_qr_pair)

        tvPreview = findViewById(R.id.tvCameraPreview)
        tvStatus = findViewById(R.id.tvQrStatus)

        findViewById<Button>(R.id.btnQrClose).setOnClickListener {
            setResult(RESULT_CANCELED)
            finish()
        }

        findViewById<Button>(R.id.btnPasteUri).setOnClickListener {
            showPasteUriDialog()
        }

        tvPreview.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
                tryOpenCamera()
            }

            override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
                configureTransform(width, height)
            }

            override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean = true
            override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit
        }
    }

    override fun onResume() {
        super.onResume()
        startBackgroundThread()
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            if (tvPreview.isAvailable) {
                tryOpenCamera()
            }
        } else {
            permLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    override fun onPause() {
        closeCamera()
        stopBackgroundThread()
        super.onPause()
    }

    private fun startBackgroundThread() {
        if (cameraThread != null) return
        cameraThread = HandlerThread("PraxLinkQrCam").also {
            it.start()
            cameraHandler = Handler(it.looper)
        }
    }

    private fun stopBackgroundThread() {
        cameraThread?.quitSafely()
        runCatching { cameraThread?.join(500) }
        cameraThread = null
        cameraHandler = null
    }

    @SuppressLint("MissingPermission")
    private fun tryOpenCamera() {
        if (cameraDevice != null || !tvPreview.isAvailable) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            return
        }

        val cm = getSystemService(CameraManager::class.java) ?: return
        val camId = chooseBackCamera(cm) ?: run {
            tvStatus.text = getString(R.string.qr_camera_unavailable)
            return
        }

        val chars = runCatching { cm.getCameraCharacteristics(camId) }.getOrNull() ?: return
        sensorOrientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
        val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return

        val previewSizes = map.getOutputSizes(SurfaceTexture::class.java)?.toList().orEmpty()
        previewSize = chooseOptimalSize(previewSizes, 1280, 720)
        val yuvSizes = map.getOutputSizes(ImageFormat.YUV_420_888)?.toList().orEmpty()
        val analyzeSize = chooseOptimalSize(yuvSizes, 960, 720)

        configureTransform(tvPreview.width, tvPreview.height)

        imageReader?.close()
        imageReader = ImageReader.newInstance(
            analyzeSize.width,
            analyzeSize.height,
            ImageFormat.YUV_420_888,
            2
        ).apply {
            setOnImageAvailableListener({ reader ->
                val img = runCatching { reader.acquireLatestImage() }.getOrNull() ?: return@setOnImageAvailableListener
                try {
                    processImage(img)
                } finally {
                    img.close()
                }
            }, cameraHandler)
        }

        runCatching {
            cm.openCamera(camId, object : CameraDevice.StateCallback() {
                override fun onOpened(camera: CameraDevice) {
                    cameraDevice = camera
                    startPreviewSession(camera)
                }

                override fun onDisconnected(camera: CameraDevice) {
                    camera.close()
                    cameraDevice = null
                }

                override fun onError(camera: CameraDevice, error: Int) {
                    camera.close()
                    cameraDevice = null
                    runOnUiThread {
                        tvStatus.text = getString(R.string.qr_camera_unavailable)
                    }
                }
            }, cameraHandler)
        }.onFailure {
            tvStatus.text = getString(R.string.qr_camera_unavailable)
        }
    }

    @Suppress("DEPRECATION")
    private fun startPreviewSession(camera: CameraDevice) {
        val texture = tvPreview.surfaceTexture ?: return
        texture.setDefaultBufferSize(previewSize.width, previewSize.height)
        val previewSurface = Surface(texture)
        val readerSurface = imageReader?.surface ?: return

        runCatching {
            val reqBuilder = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                addTarget(previewSurface)
                addTarget(readerSurface)
                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
            }

            camera.createCaptureSession(
                listOf(previewSurface, readerSurface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (cameraDevice == null) return
                        captureSession = session
                        runCatching {
                            session.setRepeatingRequest(reqBuilder.build(), null, cameraHandler)
                        }
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {
                        runOnUiThread {
                            tvStatus.text = getString(R.string.qr_camera_unavailable)
                        }
                    }
                },
                cameraHandler
            )
        }
    }

    private fun closeCamera() {
        runCatching { captureSession?.close() }
        captureSession = null
        runCatching { cameraDevice?.close() }
        cameraDevice = null
        runCatching { imageReader?.close() }
        imageReader = null
    }

    private fun chooseBackCamera(cm: CameraManager): String? {
        var fallback: String? = null
        for (id in cm.cameraIdList) {
            if (fallback == null) fallback = id
            val facing = runCatching {
                cm.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING)
            }.getOrNull()
            if (facing == CameraCharacteristics.LENS_FACING_BACK) return id
        }
        return fallback
    }

    private fun chooseOptimalSize(sizes: List<Size>, maxW: Int, maxH: Int): Size {
        val capped = sizes.filter { it.width <= maxW && it.height <= maxH && it.width >= 320 && it.height >= 240 }
        val pool = if (capped.isNotEmpty()) capped else sizes
        return pool.maxByOrNull { it.width * it.height } ?: Size(640, 480)
    }

    private fun configureTransform(viewWidth: Int, viewHeight: Int) {
        if (viewWidth <= 0 || viewHeight <= 0) return
        val swapped = sensorOrientation == 90 || sensorOrientation == 270
        val bufW = if (swapped) previewSize.height.toFloat() else previewSize.width.toFloat()
        val bufH = if (swapped) previewSize.width.toFloat() else previewSize.height.toFloat()
        if (bufW <= 0f || bufH <= 0f) return

        val viewRatio = viewWidth.toFloat() / viewHeight.toFloat()
        val bufRatio = bufW / bufH
        val scaleX: Float
        val scaleY: Float
        if (bufRatio > viewRatio) {
            scaleX = bufRatio / viewRatio
            scaleY = 1f
        } else {
            scaleX = 1f
            scaleY = viewRatio / bufRatio
        }
        val matrix = Matrix().apply {
            setScale(scaleX, scaleY, viewWidth / 2f, viewHeight / 2f)
        }
        runOnUiThread {
            tvPreview.setTransform(matrix)
        }
    }

    private fun processImage(image: Image) {
        if (decodedOnce.get()) return
        val now = System.currentTimeMillis()
        if (now - lastDecodeAttemptMs < 130L) return
        lastDecodeAttemptMs = now

        val width = image.width
        val height = image.height
        val yPlane = image.planes.firstOrNull() ?: return
        val rowStride = yPlane.rowStride
        val pixelStride = yPlane.pixelStride
        val buf = yPlane.buffer
        val needed = width * height
        if (yBuffer.size != needed) {
            yBuffer = ByteArray(needed)
        }

        if (pixelStride == 1 && rowStride == width) {
            buf.get(yBuffer, 0, needed)
        } else {
            val rowBuf = ByteArray(rowStride)
            var dst = 0
            for (row in 0 until height) {
                val remaining = buf.remaining()
                val toRead = minOf(rowStride, remaining)
                buf.get(rowBuf, 0, toRead)
                if (pixelStride == 1) {
                    System.arraycopy(rowBuf, 0, yBuffer, dst, minOf(width, toRead))
                } else {
                    var col = 0
                    while (col < width) {
                        val idx = col * pixelStride
                        yBuffer[dst + col] = if (idx < toRead) rowBuf[idx] else 0
                        col++
                    }
                }
                dst += width
            }
        }

        // First try central 70% square crop (faster & sharper), then full frame
        val side = (minOf(width, height) * 0.72f).toInt().coerceAtLeast(160)
        val left = ((width - side) / 2).coerceAtLeast(0)
        val top = ((height - side) / 2).coerceAtLeast(0)

        val text = tryDecode(yBuffer, width, height, left, top, side, side)
            ?: tryDecode(yBuffer, width, height, 0, 0, width, height)
            ?: return

        if (!PairingClient.isPairingUri(text)) {
            runOnUiThread {
                tvStatus.text = getString(R.string.qr_not_praxlink)
            }
            return
        }

        if (decodedOnce.compareAndSet(false, true)) {
            runOnUiThread {
                deliverResult(text)
            }
        }
    }

    private fun tryDecode(
        data: ByteArray,
        dataW: Int,
        dataH: Int,
        left: Int,
        top: Int,
        w: Int,
        h: Int
    ): String? {
        return try {
            val source = PlanarYUVLuminanceSource(data, dataW, dataH, left, top, w, h, false)
            val bitmap = BinaryBitmap(HybridBinarizer(source))
            qrReader.decode(bitmap, decodeHints)?.text
        } catch (_: Exception) {
            null
        } finally {
            qrReader.reset()
        }
    }

    private fun deliverResult(qrText: String) {
        setResult(RESULT_OK, Intent().putExtra(EXTRA_QR_TEXT, qrText))
        finish()
    }

    private fun showPasteUriDialog() {
        val cm = getSystemService(ClipboardManager::class.java)
        val clip = cm?.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString()?.trim().orEmpty()
        val input = EditText(this).apply {
            hint = getString(R.string.qr_paste_hint)
            setSingleLine(true)
            if (PairingClient.isPairingUri(clip)) {
                setText(clip)
                setSelection(clip.length)
            }
        }
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.btn_paste_pair_uri))
            .setView(input)
            .setPositiveButton(getString(R.string.btn_pair_now)) { _, _ ->
                val raw = input.text.toString().trim()
                if (!PairingClient.isPairingUri(raw)) {
                    Toast.makeText(this, getString(R.string.qr_not_praxlink), Toast.LENGTH_SHORT).show()
                } else {
                    deliverResult(raw)
                }
            }
            .setNegativeButton(getString(R.string.btn_cancel), null)
            .show()
    }
}
