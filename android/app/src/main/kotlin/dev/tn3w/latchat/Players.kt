// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

@file:OptIn(UnstableApi::class)

package dev.tn3w.latchat

import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import android.text.format.DateUtils
import androidx.annotation.OptIn
import androidx.compose.foundation.AndroidExternalSurface
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.PlayCircle
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.SliderState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.graphics.createBitmap
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.ByteArrayDataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import uniffi.latchat.Latchat
import uniffi.latchat.LatchatException
import uniffi.latchat.StoredMessage
import uniffi.latchat.decodePicture
import java.nio.ByteBuffer
import kotlin.time.Duration.Companion.milliseconds

private val MAX_PREVIEW_HEIGHT = 400.dp

private var playingMessage by mutableStateOf<Long?>(null)

private suspend fun Latchat.read(id: Long): ByteArray? = withContext(Dispatchers.IO) {
    try {
        file(id)
    } catch (_: LatchatException) {
        null
    }
}

@Composable
private fun rememberBitmap(id: Long, decode: (ByteArray) -> Bitmap?): State<Bitmap?> {
    val core = LocalContext.current.latchat.core
    return produceState(null, id) {
        value = core.read(id)?.let { withContext(Dispatchers.IO) { decode(it) } }
    }
}

@Composable
private fun rememberPlayer(id: Long): State<ExoPlayer?> {
    val context = LocalContext.current
    return produceState(null, id) {
        val bytes = context.latchat.core.read(id) ?: return@produceState
        val opened = context.openPlayer(bytes)
        opened.addListener(object : Player.Listener {
            override fun onPlaybackStateChanged(state: Int) {
                if (state == Player.STATE_READY) value = opened
            }
        })
        opened.prepare()
        awaitDispose(opened::release)
    }
}

private fun Context.openPlayer(bytes: ByteArray): ExoPlayer {
    // The decoders of phone makers run with more rights and are attacked more often.
    val softwareOnly = MediaCodecSelector { type, isSecure, isTunneling ->
        MediaCodecSelector.DEFAULT.getDecoderInfos(type, isSecure, isTunneling)
            .filter { it.softwareOnly }
    }
    val renderers = DefaultRenderersFactory(this).setMediaCodecSelector(softwareOnly)
    val source = ProgressiveMediaSource.Factory { ByteArrayDataSource(bytes) }
        .createMediaSource(MediaItem.fromUri(Uri.EMPTY))
    return ExoPlayer.Builder(this, renderers)
        // Android would otherwise collect statistics about what is played.
        .setUsePlatformDiagnostics(false)
        .build()
        .apply { setMediaSource(source) }
}

@Composable
private fun Fullscreen(onClose: () -> Unit, content: @Composable () -> Unit) {
    val edgeToEdge = DialogProperties(
        usePlatformDefaultWidth = false,
        decorFitsSystemWindows = false,
    )
    Dialog(onClose, edgeToEdge) {
        ProtectDialog()
        Box(Modifier.fillMaxSize().background(Color.Black), Alignment.Center) {
            content()
            IconButton(onClose, Modifier.align(Alignment.TopEnd).safeDrawingPadding()) {
                val label = stringResource(R.string.close)
                Icon(Icons.Default.Close, label, tint = Color.White)
            }
        }
    }
}

@Composable
fun Picture(message: StoredMessage) {
    var isOpen by remember { mutableStateOf(false) }
    val decoded by rememberBitmap(message.id, ::decodeBitmap)
    val picture = decoded?.asImageBitmap() ?: return

    Image(
        picture,
        message.text,
        Modifier
            .clip(MaterialTheme.shapes.medium)
            .clickable { isOpen = true }
            .fillMaxWidth()
            .heightIn(max = MAX_PREVIEW_HEIGHT),
        contentScale = ContentScale.Fit,
    )
    if (!isOpen) return
    Fullscreen({ isOpen = false }) {
        Image(picture, message.text, Modifier.fillMaxSize())
    }
}

fun decodeBitmap(bytes: ByteArray): Bitmap? {
    val picture = decodePicture(bytes) ?: return null
    return createBitmap(picture.width.toInt(), picture.height.toInt()).apply {
        copyPixelsFromBuffer(ByteBuffer.wrap(picture.pixels))
    }
}

@Composable
fun AudioPlayer(message: StoredMessage, modifier: Modifier = Modifier) {
    val player by rememberPlayer(message.id)
    val isPlaying = playingMessage == message.id
    val open = player ?: return
    // Unknown durations are negative.
    val duration = open.duration.coerceAtLeast(0)
    val position = remember(open) {
        SliderState(0f, trackRange = 0f..duration.toFloat())
    }

    LaunchedEffect(open, isPlaying) {
        if (!isPlaying) {
            open.pause()
            return@LaunchedEffect
        }
        open.play()
        while (open.playbackState != Player.STATE_ENDED) {
            position.value = open.currentPosition.toFloat()
            delay(100.milliseconds)
        }
        open.pause()
        open.seekTo(0)
        position.value = 0f
        playingMessage = null
    }
    DisposableEffect(open) {
        onDispose { if (playingMessage == message.id) playingMessage = null }
    }

    Row(modifier, Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
        FilledIconButton({ playingMessage = message.id.takeIf { !isPlaying } }) {
            val icon = if (isPlaying) Icons.Default.Pause else Icons.Default.PlayArrow
            val label = if (isPlaying) R.string.pause else R.string.play
            Icon(icon, stringResource(label))
        }
        Progress(position, Modifier.weight(1f)) { open.seekTo(it.toLong()) }
        val shown = if (position.value > 0f) position.value.toLong() else duration
        Text(
            DateUtils.formatElapsedTime(shown / 1000),
            style = MaterialTheme.typography.labelLarge,
        )
    }
}

@Composable
private fun Progress(state: SliderState, modifier: Modifier, onSeek: (Float) -> Unit) {
    val interactions = remember { MutableInteractionSource() }
    val colors = SliderDefaults.colors(
        inactiveTrackColor = LocalContentColor.current.copy(alpha = 0.3f),
    )
    Slider(
        state = state,
        onValueChange = {
            state.value = it
            onSeek(it)
        },
        modifier = modifier,
        interactionSource = interactions,
        thumb = { SliderDefaults.Thumb(interactions, thumbSize = DpSize(14.dp, 14.dp)) },
        track = {
            SliderDefaults.Track(
                it,
                Modifier.height(4.dp),
                colors = colors,
                drawStopIndicator = null,
                thumbTrackGapSize = 0.dp,
            )
        },
    )
}

@Composable
fun VideoPlayer(message: StoredMessage) {
    var isOpen by remember { mutableStateOf(false) }
    Box(
        Modifier
            .clip(MaterialTheme.shapes.medium)
            .clickable { isOpen = true }
            .fillMaxWidth()
            .aspectRatio(16f / 9)
            .background(Color.Black),
        Alignment.Center,
    ) {
        Icon(
            Icons.Default.PlayCircle,
            stringResource(R.string.play),
            Modifier.size(56.dp),
            Color.White,
        )
    }
    if (isOpen) FullscreenVideo(message.id) { isOpen = false }
}

@Composable
private fun FullscreenVideo(id: Long, onClose: () -> Unit) {
    val player by rememberPlayer(id)
    var ratio by remember { mutableFloatStateOf(1f) }
    val close by rememberUpdatedState(onClose)
    Fullscreen(onClose) {
        val open = player ?: return@Fullscreen
        DisposableEffect(open) {
            val listener = object : Player.Listener {
                override fun onVideoSizeChanged(size: VideoSize) {
                    if (size.height > 0) ratio = size.width.toFloat() / size.height
                }

                override fun onPlaybackStateChanged(state: Int) {
                    if (state == Player.STATE_ENDED) close()
                }
            }
            open.addListener(listener)
            onDispose { open.removeListener(listener) }
        }
        AndroidExternalSurface(Modifier.aspectRatio(ratio), isSecure = hidesScreen()) {
            onSurface { surface, _, _ ->
                open.setVideoSurface(surface)
                open.play()
                surface.onDestroyed { open.clearVideoSurface(surface) }
            }
        }
    }
}
