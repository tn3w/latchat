package dev.tn3w.latchat

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaDataSource
import android.media.MediaMetadataRetriever
import android.media.MediaPlayer
import android.text.format.DateUtils
import android.view.SurfaceView
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.PlayCircle
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import uniffi.latchat.StoredMessage

private class BytesSource(private val bytes: ByteArray) : MediaDataSource() {
    override fun getSize() = bytes.size.toLong()

    override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int): Int {
        if (position >= bytes.size) return -1
        val start = position.toInt()
        val length = minOf(size, bytes.size - start)
        bytes.copyInto(buffer, offset, start, start + length)
        return length
    }

    override fun close() = Unit
}

@Composable
private fun rememberBitmap(id: Long, decode: (ByteArray) -> Bitmap?): State<Bitmap?> {
    val core = LocalContext.current.latchat.core
    return produceState(null, id) {
        value = withContext(Dispatchers.IO) { decode(core.file(id)) }
    }
}

@Composable
private fun rememberPlayer(id: Long): State<MediaPlayer?> {
    val core = LocalContext.current.latchat.core
    val player = produceState<MediaPlayer?>(null, id) {
        val source = withContext(Dispatchers.IO) { BytesSource(core.file(id)) }
        val opened = MediaPlayer()
        opened.setDataSource(source)
        opened.setOnPreparedListener { value = opened }
        opened.prepareAsync()
        awaitDispose(opened::release)
    }
    return player
}

@Composable
fun Picture(message: StoredMessage) {
    val picture by rememberBitmap(message.id, ::decodePicture)
    picture?.let { Image(it.asImageBitmap(), message.text, Modifier.fillMaxWidth()) }
}

private fun decodePicture(bytes: ByteArray): Bitmap? {
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
    val longest = maxOf(options.outWidth, options.outHeight)
    options.inSampleSize = longest / MAX_PICTURE_SIDE + 1
    options.inJustDecodeBounds = false
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
}

@Composable
fun AudioPlayer(message: StoredMessage) {
    val player by rememberPlayer(message.id)
    var isPlaying by remember { mutableStateOf(false) }
    val open = player ?: return
    val position = remember(open) {
        SliderState(0f, trackRange = 0f..open.duration.toFloat())
    }

    LaunchedEffect(open, isPlaying) {
        if (!isPlaying) return@LaunchedEffect
        open.start()
        while (open.isPlaying) {
            position.value = open.currentPosition.toFloat()
            delay(100.milliseconds)
        }
        isPlaying = false
    }

    Row(verticalAlignment = Alignment.CenterVertically) {
        IconButton({
            if (isPlaying) open.pause()
            isPlaying = !isPlaying
        }) {
            val icon = if (isPlaying) Icons.Default.Pause else Icons.Default.PlayArrow
            val label = if (isPlaying) R.string.pause else R.string.play
            Icon(icon, stringResource(label))
        }
        Slider(
            state = position,
            onValueChange = {
                position.value = it
                open.seekTo(it.toInt())
            },
            modifier = Modifier.weight(1f),
        )
        Text(DateUtils.formatElapsedTime(open.duration / 1000L))
    }
}

@Composable
fun VideoPlayer(message: StoredMessage) {
    var isOpen by remember { mutableStateOf(false) }
    val preview by rememberBitmap(message.id, ::decodeFirstFrame)
    Box(Modifier.clickable { isOpen = true }, Alignment.Center) {
        preview?.let { Image(it.asImageBitmap(), null, Modifier.fillMaxWidth()) }
        Icon(
            Icons.Default.PlayCircle,
            stringResource(R.string.play),
            Modifier.size(56.dp),
            Color.White,
        )
    }
    if (isOpen) FullscreenVideo(message.id) { isOpen = false }
}

private fun decodeFirstFrame(bytes: ByteArray): Bitmap? =
    MediaMetadataRetriever().use { retriever ->
        retriever.setDataSource(BytesSource(bytes))
        retriever.frameAtTime
    }

@Composable
private fun FullscreenVideo(id: Long, onClose: () -> Unit) {
    val player by rememberPlayer(id)
    Dialog(onClose, DialogProperties(usePlatformDefaultWidth = false)) {
        Box(Modifier.fillMaxSize().background(Color.Black), Alignment.Center) {
            val open = player ?: return@Box
            DisposableEffect(open) {
                open.setOnCompletionListener { onClose() }
                onDispose { open.setOnCompletionListener(null) }
            }
            AndroidView(
                factory = { context ->
                    SurfaceView(context).apply {
                        holder.addCallback(
                            SurfaceReady {
                                open.setDisplay(holder)
                                open.start()
                            },
                        )
                    }
                },
                modifier = Modifier.aspectRatio(
                    open.videoWidth.toFloat() / open.videoHeight,
                ),
            )
        }
    }
}
