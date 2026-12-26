// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.Manifest
import android.os.SystemClock
import android.text.format.DateUtils
import android.view.WindowManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.AndroidExternalSurface
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Call
import androidx.compose.material.icons.filled.CallEnd
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.MicOff
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.Latchat
import kotlin.time.Duration.Companion.seconds

private val PREVIEW_WIDTH = 100.dp
private const val PORTRAIT = VIDEO_HEIGHT.toFloat() / VIDEO_WIDTH

@Composable
fun CallScreen(call: CallStatus) {
    KeepScreenOn()
    BackHandler {}
    var isMuted by rememberSaveable { mutableStateOf(false) }
    val isConnected = call.state == CallState.CONNECTED
    val media = if (isConnected) rememberMedia(call, isMuted) else null
    val showsVideo = media != null && call.video

    Surface(
        Modifier.fillMaxSize(),
        color = if (showsVideo) Color.Black else MaterialTheme.colorScheme.surface,
    ) {
        if (media != null && showsVideo) Videos(media)
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().padding(16.dp),
            Arrangement.SpaceBetween,
            Alignment.CenterHorizontally,
        ) {
            val besidePreview =
                Modifier.align(Alignment.Start).padding(end = PREVIEW_WIDTH + 16.dp)
            Panel(showsVideo, if (showsVideo) besidePreview else Modifier) {
                Status(call, isMuted)
            }
            if (call.state == CallState.ENDED) return@Column
            Panel(showsVideo) {
                Row(horizontalArrangement = Arrangement.spacedBy(40.dp)) {
                    if (call.state == CallState.INCOMING) AnswerButton(call.video)
                    if (media != null) {
                        MuteButton(isMuted) {
                            isMuted = !isMuted
                            media.isMuted = isMuted
                        }
                    }
                    EndButton(call.state)
                }
            }
        }
    }
}

@Composable
private fun Panel(
    isOverVideo: Boolean,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    Surface(
        modifier,
        color = if (isOverVideo) Color.Black.copy(alpha = 0.5f) else Color.Transparent,
        contentColor = if (isOverVideo) Color.White else colors.onSurface,
        shape = MaterialTheme.shapes.extraLarge,
    ) {
        Box(Modifier.padding(16.dp)) { content() }
    }
}

@Composable
private fun Status(call: CallStatus, isMuted: Boolean) {
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        Text(
            call.name,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            style = MaterialTheme.typography.headlineMedium,
        )
        val state = stringResource(describe(call))
        val isConnected = call.state == CallState.CONNECTED
        Text(if (isConnected) "$state · ${callDuration()}" else state)
        if (isMuted) Text(stringResource(R.string.microphone_off))
    }
}

private fun describe(call: CallStatus) = when (call.state) {
    CallState.PREPARING -> R.string.call_preparing

    CallState.RINGING -> R.string.call_ringing

    CallState.INCOMING ->
        if (call.video) R.string.call_incoming_video else R.string.call_incoming

    CallState.CONNECTING -> R.string.call_connecting

    CallState.CONNECTED -> R.string.call_connected

    CallState.ENDED -> R.string.call_ended
}

@Composable
private fun callDuration(): String {
    val connectedAt = LocalContext.current.latchat.callConnectedAt
    val seconds by produceState(0L) {
        while (true) {
            value = (SystemClock.elapsedRealtime() - connectedAt) / 1000
            delay(1.seconds)
        }
    }
    return DateUtils.formatElapsedTime(seconds)
}

@Composable
private fun rememberMedia(call: CallStatus, isMuted: Boolean): CallMedia {
    val application = LocalContext.current.latchat
    val media = remember {
        CallMedia(application, application.core, call.video).also { it.isMuted = isMuted }
    }
    DisposableEffect(media) {
        application.onMedia = media::receive
        media.start()
        onDispose {
            application.onMedia = {}
            media.stop()
        }
    }
    return media
}

@Composable
private fun Videos(media: CallMedia) {
    val isSideways by media.isRemoteSideways.collectAsState()
    Box(Modifier.fillMaxSize(), Alignment.Center) {
        AndroidExternalSurface(
            Modifier.aspectRatio(if (isSideways) 1 / PORTRAIT else PORTRAIT),
            isSecure = hidesScreen(),
        ) {
            onSurface { surface, _, _ -> media.showRemoteVideo(surface) }
        }
        OwnVideo(media, Modifier.align(Alignment.TopEnd))
    }
}

@Composable
private fun OwnVideo(media: CallMedia, modifier: Modifier) {
    val rotation = key(LocalConfiguration.current) { LocalView.current.display.rotation }
    val width = PREVIEW_WIDTH
    val height = width / PORTRAIT
    val isSideways = rotation % 2 == 1
    Box(
        modifier
            .safeDrawingPadding()
            .padding(16.dp)
            .size(if (isSideways) DpSize(height, width) else DpSize(width, height))
            .clip(MaterialTheme.shapes.large),
        Alignment.Center,
    ) {
        AndroidEmbeddedExternalSurface(
            Modifier.requiredSize(width, height).rotate(-90f * rotation),
            surfaceSize = IntSize(VIDEO_WIDTH, VIDEO_HEIGHT),
        ) {
            onSurface { surface, _, _ -> media.showOwnVideo(surface) }
        }
    }
}

@Composable
private fun AnswerButton(video: Boolean) {
    val answer = rememberCallAction { core, _ -> core.acceptCall() }
    val color = MaterialTheme.colorScheme.primary
    CallButton(Icons.Default.Call, R.string.answer, color) { answer(video) }
}

@Composable
private fun MuteButton(isMuted: Boolean, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    if (isMuted) {
        CallButton(Icons.Default.MicOff, R.string.unmute, colors.primary, onClick)
    } else {
        CallButton(Icons.Default.Mic, R.string.mute, colors.secondaryContainer, onClick)
    }
}

@Composable
private fun EndButton(state: CallState) {
    val action = rememberAction()
    val label = if (state == CallState.INCOMING) R.string.decline else R.string.hang_up
    CallButton(Icons.Default.CallEnd, label, MaterialTheme.colorScheme.error) {
        action { it.endCall() }
    }
}

@Composable
private fun CallButton(icon: ImageVector, label: Int, color: Color, onClick: () -> Unit) {
    val text = stringResource(label)
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        FilledIconButton(
            onClick,
            Modifier.size(72.dp),
            colors = IconButtonDefaults.filledIconButtonColors(color),
        ) {
            Icon(icon, text, Modifier.size(32.dp))
        }
        Text(text, Modifier.padding(top = 8.dp).clearAndSetSemantics {})
    }
}

@Composable
fun rememberCallAction(call: suspend (Latchat, Boolean) -> Unit): (Boolean) -> Unit {
    val action = rememberAction()
    val latest by rememberUpdatedState(call)
    var isVideo by remember { mutableStateOf(false) }
    val request = ActivityResultContracts.RequestMultiplePermissions()
    val permissions = rememberLauncherForActivityResult(request) { granted ->
        if (granted.values.all { it }) action { latest(it, isVideo) }
    }
    return { video ->
        isVideo = video
        val needed = listOfNotNull(
            Manifest.permission.RECORD_AUDIO,
            Manifest.permission.CAMERA.takeIf { video },
        )
        permissions.launch(needed.toTypedArray())
    }
}

@Composable
private fun KeepScreenOn() {
    val window = LocalActivity.current?.window ?: return
    DisposableEffect(window) {
        val flag = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
        window.addFlags(flag)
        onDispose { window.clearFlags(flag) }
    }
}
