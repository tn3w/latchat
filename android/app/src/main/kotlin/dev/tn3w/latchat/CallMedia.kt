// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager.FEATURE_CAMERA_ANY
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.display.DisplayManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
import android.media.MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.MediaRecorder
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.view.Display
import android.view.Surface
import kotlinx.coroutines.flow.MutableStateFlow
import uniffi.latchat.Latchat
import uniffi.latchat.Media
import uniffi.latchat.MediaKind
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

const val VIDEO_WIDTH = 640
const val VIDEO_HEIGHT = 480
private const val MAX_VIDEO_BITRATE = 250_000
private const val MIN_VIDEO_BITRATE = 40_000
private const val VIDEO_BITRATE_STEP = 1_000
private const val VIDEO_FRAME_RATE = 15
private const val KEYFRAME_SECONDS = 5
private const val SAMPLE_RATE = 48_000
private const val AUDIO_BITRATE = 24_000
private const val FRAME_BYTES = SAMPLE_RATE / 50 * 2
private const val PRE_SKIP = 312
private const val SEEK_PRE_ROLL_NANOSECONDS = 80_000_000L
private const val MAX_WAITING_AUDIO = 25
private const val TIMEOUT_MICROSECONDS = 10_000L

class CallMedia(
    private val context: Context,
    private val core: Latchat,
    private val hasVideo: Boolean,
) {
    private val receivedAudio = ArrayBlockingQueue<ByteArray>(MAX_WAITING_AUDIO)
    private val receivedVideo = ArrayBlockingQueue<ByteArray>(VIDEO_FRAME_RATE * 2)
    private val audioManager = context.getSystemService(AudioManager::class.java)
    private var camera: Camera? = null

    @Volatile
    private var isRunning = false

    @Volatile
    var isMuted = false

    val isRemoteSideways = MutableStateFlow(false)

    fun start() {
        isRunning = true
        audioManager.mode = AudioManager.MODE_IN_COMMUNICATION
        @Suppress("DEPRECATION")
        audioManager.isSpeakerphoneOn = hasVideo
        runInThread("record audio", ::recordAudio)
        runInThread("play audio", ::playAudio)
    }

    fun stop() {
        isRunning = false
        camera?.close()
        audioManager.mode = AudioManager.MODE_NORMAL
    }

    fun receive(media: Media) {
        val queue = if (media.kind == MediaKind.AUDIO) receivedAudio else receivedVideo
        while (!queue.offer(media.bytes)) queue.poll()
    }

    fun showRemoteVideo(surface: Surface) {
        runInThread("play video") { playVideo(surface) }
    }

    private fun runInThread(name: String, work: () -> Unit) = thread(name = name) {
        try {
            work()
        } catch (_: RuntimeException) {
            core.endCall()
        } catch (_: IOException) {
            core.endCall()
        }
    }

    fun showOwnVideo(preview: Surface) {
        val hasCamera = context.packageManager.hasSystemFeature(FEATURE_CAMERA_ANY)
        if (!hasCamera || camera != null) return
        camera = Camera(context, preview, ::sendVideo).also(Camera::open)
    }

    private fun sendVideo(frame: ByteArray) =
        core.sendMedia(Media(MediaKind.VIDEO, frame))

    @SuppressLint("MissingPermission")
    private fun recordAudio() {
        val size = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        val recorder = AudioRecord(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
            maxOf(size, FRAME_BYTES * 4),
        )
        val encoder = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
        encoder.configure(audioFormat(), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        encoder.start()
        recorder.startRecording()

        val samples = ByteArray(FRAME_BYTES)
        while (isRunning) {
            val length = recorder.read(samples, 0, samples.size)
            if (length <= 0) break
            if (isMuted) samples.fill(0)
            encoder.feed(samples, length)
            encoder.drain { core.sendMedia(Media(MediaKind.AUDIO, it)) }
        }
        recorder.release()
        encoder.release()
    }

    private fun playAudio() {
        val format = audioFormat().apply {
            setByteBuffer("csd-0", opusHeader())
            setByteBuffer("csd-1", nanoseconds(PRE_SKIP * 1_000_000_000L / SAMPLE_RATE))
            setByteBuffer("csd-2", nanoseconds(SEEK_PRE_ROLL_NANOSECONDS))
        }
        val decoder = createSoftwareDecoder(MediaFormat.MIMETYPE_AUDIO_OPUS)
        decoder.configure(format, null, null, 0)
        decoder.start()
        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build(),
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setSampleRate(SAMPLE_RATE)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .build(),
            )
            .setBufferSizeInBytes(FRAME_BYTES * 8)
            .build()
        track.play()

        while (isRunning) {
            val packet = receivedAudio.poll(100, TimeUnit.MILLISECONDS) ?: continue
            decoder.feed(packet, packet.size)
            decoder.drain { track.write(it, 0, it.size) }
        }
        track.release()
        decoder.release()
    }

    private fun playVideo(surface: Surface) {
        var decoder: MediaCodec? = null
        var rotation: Byte = 0
        while (isRunning && surface.isValid) {
            val frame = receivedVideo.poll(100, TimeUnit.MILLISECONDS) ?: continue
            if (frame[0] !in 0..3) continue
            val picture = frame.copyOfRange(1, frame.size)
            if (frame[0] != rotation) {
                decoder?.release()
                decoder = null
                rotation = frame[0]
            }
            isRemoteSideways.value = rotation % 2 == 0
            val open = decoder ?: openDecoder(surface, rotation * 90)
            decoder = open
            open.feed(picture, picture.size)
            open.render()
        }
        decoder?.release()
    }

    private fun openDecoder(surface: Surface, rotation: Int): MediaCodec {
        val type = MediaFormat.MIMETYPE_VIDEO_AVC
        val format = MediaFormat.createVideoFormat(type, VIDEO_WIDTH, VIDEO_HEIGHT)
        format.setInteger(MediaFormat.KEY_ROTATION, rotation)
        return createSoftwareDecoder(type).apply {
            configure(format, surface, null, 0)
            start()
        }
    }
}

private class Camera(
    context: Context,
    private val preview: Surface,
    private val send: (ByteArray) -> Boolean,
) {
    private val manager = context.getSystemService(CameraManager::class.java)
    private val display = context.getSystemService(DisplayManager::class.java)
        .getDisplay(Display.DEFAULT_DISPLAY)
    private val worker = HandlerThread("camera").apply { start() }
    private val handler = Handler(worker.looper)
    private val encoder = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
    private var device: CameraDevice? = null
    private var header = ByteArray(0)
    private var needsKeyframe = false

    @SuppressLint("MissingPermission")
    fun open() {
        val id = manager.cameraIdList.minByOrNull { facing(it) } ?: return
        val orientation = manager.getCameraCharacteristics(id)
            .get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0

        val direction = if (facing(id) == CameraMetadata.LENS_FACING_FRONT) 1 else -1
        encoder.setCallback(EncoderCallback(orientation / 90, direction), handler)
        encoder.configure(videoFormat(), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val target = encoder.createInputSurface()
        encoder.start()
        manager.openCamera(id, DeviceCallback(target), handler)
    }

    fun close() {
        handler.post {
            device?.close()
            encoder.stop()
            encoder.release()
            worker.quitSafely()
        }
    }

    private fun facing(id: String) =
        manager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING) ?: 0

    private fun videoFormat() = MediaFormat.createVideoFormat(
        MediaFormat.MIMETYPE_VIDEO_AVC,
        VIDEO_WIDTH,
        VIDEO_HEIGHT,
    ).apply {
        setInteger(MediaFormat.KEY_COLOR_FORMAT, COLOR_FormatSurface)
        setInteger(MediaFormat.KEY_BIT_RATE, MAX_VIDEO_BITRATE)
        setInteger(MediaFormat.KEY_BITRATE_MODE, BITRATE_MODE_CBR)
        setInteger(MediaFormat.KEY_FRAME_RATE, VIDEO_FRAME_RATE)
        setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER, VIDEO_FRAME_RATE.toFloat())
        setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, KEYFRAME_SECONDS)
    }

    private inner class EncoderCallback(
        private val orientation: Int,
        private val direction: Int,
    ) : MediaCodec.Callback() {
        private var rotation: Byte = 0
        private var bitrate = MAX_VIDEO_BITRATE

        override fun onOutputBufferAvailable(
            codec: MediaCodec,
            index: Int,
            info: MediaCodec.BufferInfo,
        ) {
            val picture = codec.read(index, info)
            codec.releaseOutputBuffer(index, false)
            val isKeyframe = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
            val isHeader = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
            if (isHeader) header = picture
            if (isHeader || (needsKeyframe && !isKeyframe)) return

            if (isKeyframe) rotation = currentRotation()
            val frame = if (isKeyframe) header + picture else picture
            needsKeyframe = !send(byteArrayOf(rotation) + frame)
            if (needsKeyframe) requestKeyframe()
            adaptBitrate()
        }

        private fun currentRotation() =
            (orientation + direction * display.rotation).mod(4).toByte()

        private fun adaptBitrate() {
            val wanted = if (needsKeyframe) bitrate / 2 else bitrate + VIDEO_BITRATE_STEP
            bitrate = wanted.coerceIn(MIN_VIDEO_BITRATE, MAX_VIDEO_BITRATE)
            val change = Bundle()
            change.putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitrate)
            encoder.setParameters(change)
        }

        private fun requestKeyframe() {
            val request = Bundle()
            request.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            encoder.setParameters(request)
        }

        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) = Unit

        override fun onError(codec: MediaCodec, error: MediaCodec.CodecException) = Unit

        override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) = Unit
    }

    private inner class DeviceCallback(private val target: Surface) :
        CameraDevice.StateCallback() {
        override fun onOpened(opened: CameraDevice) {
            device = opened
            val surfaces = listOf(preview, target)
            val request = opened.createCaptureRequest(CameraDevice.TEMPLATE_RECORD)
            surfaces.forEach(request::addTarget)

            val callback = object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(session: CameraCaptureSession) {
                    session.setRepeatingRequest(request.build(), null, handler)
                }

                override fun onConfigureFailed(session: CameraCaptureSession) = Unit
            }
            @Suppress("DEPRECATION")
            opened.createCaptureSession(surfaces, callback, handler)
        }

        override fun onDisconnected(device: CameraDevice) = device.close()

        override fun onError(device: CameraDevice, error: Int) = device.close()
    }
}

// Hardware decoders of vendors are a common target of attacks without any tap.
private fun createSoftwareDecoder(type: String): MediaCodec {
    val software = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.find {
        !it.isEncoder && it.isSoftwareOnly && type in it.supportedTypes
    }
    return if (software == null) {
        MediaCodec.createDecoderByType(type)
    } else {
        MediaCodec.createByCodecName(software.name)
    }
}

private fun audioFormat() =
    MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, SAMPLE_RATE, 1).apply {
        setInteger(MediaFormat.KEY_BIT_RATE, AUDIO_BITRATE)
        setInteger(MediaFormat.KEY_BITRATE_MODE, BITRATE_MODE_CBR)
    }

private fun opusHeader() = ByteBuffer.allocate(19).apply {
    order(ByteOrder.LITTLE_ENDIAN)
    put("OpusHead".toByteArray())
    put(1)
    put(1)
    putShort(PRE_SKIP.toShort())
    putInt(SAMPLE_RATE)
    putShort(0)
    put(0)
    flip()
}

private fun nanoseconds(value: Long) = ByteBuffer.allocate(8).apply {
    order(ByteOrder.nativeOrder())
    putLong(value)
    flip()
}

private fun MediaCodec.feed(bytes: ByteArray, length: Int) {
    val index = dequeueInputBuffer(TIMEOUT_MICROSECONDS)
    if (index < 0) return
    getInputBuffer(index)?.put(bytes, 0, length)
    queueInputBuffer(index, 0, length, System.nanoTime() / 1000, 0)
}

private fun MediaCodec.drain(use: (ByteArray) -> Unit) {
    val info = MediaCodec.BufferInfo()
    while (true) {
        val index = dequeueOutputBuffer(info, 0)
        if (index == MediaCodec.INFO_TRY_AGAIN_LATER) return
        if (index < 0) continue
        val bytes = read(index, info)
        releaseOutputBuffer(index, false)
        if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) use(bytes)
    }
}

private fun MediaCodec.render() {
    val info = MediaCodec.BufferInfo()
    while (true) {
        val index = dequeueOutputBuffer(info, 0)
        if (index == MediaCodec.INFO_TRY_AGAIN_LATER) return
        if (index >= 0) releaseOutputBuffer(index, true)
    }
}

private fun MediaCodec.read(index: Int, info: MediaCodec.BufferInfo): ByteArray {
    val bytes = ByteArray(info.size)
    getOutputBuffer(index)?.run {
        position(info.offset)
        get(bytes)
    }
    return bytes
}
