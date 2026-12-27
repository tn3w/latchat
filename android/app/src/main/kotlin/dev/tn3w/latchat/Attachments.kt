// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

@file:OptIn(UnstableApi::class)

package dev.tn3w.latchat

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.media.MediaMetadataRetriever
import android.media.MediaMetadataRetriever.METADATA_KEY_DURATION
import android.media.MediaMetadataRetriever.METADATA_KEY_HAS_VIDEO
import android.media.MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT
import android.media.MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH
import android.media.MediaRecorder
import android.net.Uri
import android.provider.OpenableColumns
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.audio.ChannelMixingAudioProcessor
import androidx.media3.common.audio.ChannelMixingMatrix
import androidx.media3.common.audio.SonicAudioProcessor
import androidx.media3.common.util.UnstableApi
import androidx.media3.effect.FrameDropEffect
import androidx.media3.effect.Presentation
import androidx.media3.transformer.AudioEncoderSettings
import androidx.media3.transformer.Composition
import androidx.media3.transformer.DefaultEncoderFactory
import androidx.media3.transformer.EditedMediaItem
import androidx.media3.transformer.Effects
import androidx.media3.transformer.ExportException
import androidx.media3.transformer.ExportResult
import androidx.media3.transformer.InAppMp4Muxer
import androidx.media3.transformer.Transformer
import androidx.media3.transformer.VideoEncoderSettings
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import kotlin.coroutines.resume

const val MAX_VOICE_SECONDS = 5 * 60
const val VOICE_MESSAGE_FILE = "Voice message.ogg"
private const val MAX_PICTURE_SIDE = 2048
private const val MAX_FILE_SIZE = 1024 * 1024
private const val SAMPLE_RATE = 48_000
private const val SPEECH_BITRATE = 24_000
private const val MAX_AUDIO_BITRATE = 96_000
private const val MIN_AUDIO_BITRATE = 12_000
private const val MAX_VIDEO_BITRATE = 1_500_000
private const val MIN_VIDEO_BITRATE = 40_000
private val SIZE_ATTEMPTS = listOf(0.9, 0.6, 0.35)

class AttachmentFile(val name: String, val mime: String, val bytes: ByteArray)

suspend fun Context.readAttachment(uri: Uri): AttachmentFile? = try {
    reencode(uri)
} catch (_: IOException) {
    null
} catch (_: RuntimeException) {
    null
}

// Encoding again removes the location and other metadata.
private suspend fun Context.reencode(uri: Uri): AttachmentFile? {
    val mime = typeOf(uri)
    if (mime.startsWith("image/")) {
        return AttachmentFile("picture.jpg", "image/jpeg", reencodePicture(uri))
    }
    if (mime.startsWith("video/")) {
        val video = reencodeMedia(uri, isVideo = true) ?: return null
        return AttachmentFile("video.mp4", "video/mp4", video)
    }

    val stream = contentResolver.openInputStream(uri)
    val bytes = stream?.use { it.readUntil(MAX_FILE_SIZE) } ?: return null
    if (bytes.size <= MAX_FILE_SIZE) return AttachmentFile(fileName(uri), mime, bytes)
    if (!mime.startsWith("audio/")) return null

    val audio = reencodeMedia(uri, isVideo = false) ?: return null
    val name = File(fileName(uri)).nameWithoutExtension
    return AttachmentFile("$name.m4a", "audio/mp4", audio)
}

// Apps do not always know what they share, but its location must be removed anyway.
private fun Context.typeOf(uri: Uri): String {
    val claimed = contentResolver.getType(uri) ?: "application/octet-stream"
    if (claimed.substringBefore('/') in setOf("image", "video", "audio")) return claimed

    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    contentResolver.openInputStream(uri)?.use {
        BitmapFactory.decodeStream(it, null, options)
    }
    return options.outMimeType ?: if (hasVideo(uri)) "video/mp4" else claimed
}

private fun Context.hasVideo(uri: Uri): Boolean = try {
    MediaMetadataRetriever().use {
        it.setDataSource(this, uri)
        it.extractMetadata(METADATA_KEY_HAS_VIDEO) != null
    }
} catch (_: RuntimeException) {
    false
}

private fun InputStream.readUntil(limit: Int): ByteArray {
    val output = ByteArrayOutputStream()
    val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
    while (output.size() <= limit) {
        val length = read(buffer)
        if (length < 0) break
        output.write(buffer, 0, length)
    }
    return output.toByteArray()
}

private fun Context.reencodePicture(uri: Uri): ByteArray {
    val source = ImageDecoder.createSource(contentResolver, uri)
    val picture = ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
        decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        val longest = maxOf(info.size.width, info.size.height)
        if (longest > MAX_PICTURE_SIDE) {
            decoder.setTargetSampleSize(longest / MAX_PICTURE_SIDE + 1)
        }
    }
    return (85 downTo 5 step 10).asSequence()
        .map { quality ->
            val output = ByteArrayOutputStream()
            picture.compress(Bitmap.CompressFormat.JPEG, quality, output)
            output.toByteArray()
        }
        .first { it.size <= MAX_FILE_SIZE }
}

private suspend fun Context.reencodeMedia(uri: Uri, isVideo: Boolean): ByteArray? {
    val source = readSource(uri) ?: return null
    val target = File.createTempFile("media", null, cacheDir)
    try {
        for (share in SIZE_ATTEMPTS) {
            val bitrate = (MAX_FILE_SIZE * 8 * share / source.seconds).toInt()
            val transformer = transformer(bitrate, isVideo) ?: return null
            val item = editedItem(uri, source, bitrate, isVideo)
            if (!transformer.export(item, target)) return null
            if (target.length() <= MAX_FILE_SIZE) return target.readBytes()
        }
        return null
    } finally {
        target.delete()
    }
}

private class MediaSource(val seconds: Double, val shortSide: Int)

private fun Context.readSource(uri: Uri): MediaSource? =
    MediaMetadataRetriever().use { retriever ->
        retriever.setDataSource(this, uri)
        val read = { key: Int -> retriever.extractMetadata(key)?.toIntOrNull() }
        val milliseconds = read(METADATA_KEY_DURATION)?.takeIf { it > 0 }
        val width = read(METADATA_KEY_VIDEO_WIDTH) ?: 0
        val height = read(METADATA_KEY_VIDEO_HEIGHT) ?: 0
        milliseconds?.let { MediaSource(it / 1000.0, minOf(width, height)) }
    }

private fun Context.transformer(bitrate: Int, isVideo: Boolean): Transformer? {
    val video = bitrate - SPEECH_BITRATE
    val audio = if (isVideo) SPEECH_BITRATE else bitrate
    if (audio < MIN_AUDIO_BITRATE || (isVideo && video < MIN_VIDEO_BITRATE)) return null

    val audioSettings = AudioEncoderSettings.Builder()
        .setBitrate(audio.coerceAtMost(MAX_AUDIO_BITRATE))
        .build()
    val videoSettings = VideoEncoderSettings.Builder()
        .setBitrate(video.coerceIn(MIN_VIDEO_BITRATE, MAX_VIDEO_BITRATE))
        .build()
    val encoders = DefaultEncoderFactory.Builder(this)
        .setRequestedAudioEncoderSettings(audioSettings)
        .setRequestedVideoEncoderSettings(videoSettings)
        .build()
    return Transformer.Builder(this)
        .setAudioMimeType(MimeTypes.AUDIO_OPUS)
        .setVideoMimeType(MimeTypes.VIDEO_H265)
        .setEncoderFactory(encoders)
        // The muxer would copy metadata such as the location.
        .setMuxerFactory(InAppMp4Muxer.Factory { it.clear() })
        .setLooper(mainLooper)
        .build()
}

private fun editedItem(
    uri: Uri,
    source: MediaSource,
    bitrate: Int,
    isVideo: Boolean,
): EditedMediaItem {
    val side = when {
        bitrate >= 800_000 -> 720
        bitrate >= 300_000 -> 480
        bitrate >= 120_000 -> 360
        else -> 240
    }
    val frameRate = if (side > 360) 30f else 15f
    val resampler = SonicAudioProcessor().apply { setOutputSampleRateHz(SAMPLE_RATE) }
    val mixer = ChannelMixingAudioProcessor().apply {
        for (channels in 1..8) {
            val equalShares = FloatArray(channels) { 1f / channels }
            putChannelMixingMatrix(ChannelMixingMatrix(channels, 1, equalShares))
        }
    }
    val videoEffects = listOf(
        FrameDropEffect.createDefaultFrameDropEffect(frameRate),
        Presentation.createForShortSide(side.coerceAtMost(source.shortSide)),
    )
    return EditedMediaItem.Builder(MediaItem.fromUri(uri))
        .setRemoveVideo(!isVideo)
        .setEffects(
            Effects(listOf(mixer, resampler), if (isVideo) videoEffects else emptyList()),
        )
        .build()
}

private suspend fun Transformer.export(item: EditedMediaItem, target: File): Boolean =
    withContext(Dispatchers.Main) {
        suspendCancellableCoroutine { continuation ->
            addListener(object : Transformer.Listener {
                override fun onCompleted(composition: Composition, result: ExportResult) =
                    continuation.resume(true)

                override fun onError(
                    composition: Composition,
                    result: ExportResult,
                    exception: ExportException,
                ) = continuation.resume(false)
            })
            start(item, target.path)
        }
    }

private fun Context.fileName(uri: Uri): String {
    val columns = arrayOf(OpenableColumns.DISPLAY_NAME)
    val cursor = contentResolver.query(uri, columns, null, null, null)
    return cursor?.use { if (it.moveToFirst()) it.getString(0) else null } ?: "file"
}

class VoiceRecorder(context: Context) {
    private val target = File.createTempFile("voice", null, context.cacheDir)

    @Suppress("DEPRECATION")
    private val recorder = MediaRecorder().apply {
        setAudioSource(MediaRecorder.AudioSource.MIC)
        setOutputFormat(MediaRecorder.OutputFormat.OGG)
        setAudioEncoder(MediaRecorder.AudioEncoder.OPUS)
        setAudioSamplingRate(SAMPLE_RATE)
        setAudioEncodingBitRate(SPEECH_BITRATE)
        setMaxDuration(MAX_VOICE_SECONDS * 1000)
        setOutputFile(target)
        prepare()
        start()
    }

    fun cancel() {
        finish()
    }

    fun finish(): ByteArray? {
        try {
            recorder.stop()
            return target.readBytes()
        } catch (_: RuntimeException) {
            return null
        } finally {
            recorder.release()
            target.delete()
        }
    }
}
