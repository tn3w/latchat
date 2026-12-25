package dev.tn3w.latchat

import android.Manifest
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.Latchat

@Composable
fun CallScreen(call: CallStatus) {
    val action = rememberAction()
    KeepScreenOn()
    BackHandler {}

    Surface(Modifier.fillMaxSize()) {
        val media = if (call.state == CallState.CONNECTED) rememberMedia(call) else null
        if (media != null && call.video) Videos(media)

        Column(
            Modifier.fillMaxSize().safeDrawingPadding().padding(32.dp),
            Arrangement.SpaceBetween,
            Alignment.CenterHorizontally,
        ) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text(call.name, style = MaterialTheme.typography.headlineLarge)
                Text(stringResource(describe(call.state)))
            }
            Row(horizontalArrangement = Arrangement.spacedBy(32.dp)) {
                if (call.state == CallState.INCOMING) AnswerButton(call.video)
                if (media != null) MuteButton(media)
                val red = MaterialTheme.colorScheme.error
                val colors = IconButtonDefaults.filledIconButtonColors(red)
                FilledIconButton({ action { it.endCall() } }, colors = colors) {
                    Icon(Icons.Default.CallEnd, stringResource(R.string.hang_up))
                }
            }
        }
    }
}

private fun describe(state: CallState) = when (state) {
    CallState.PREPARING -> R.string.call_preparing
    CallState.RINGING -> R.string.call_ringing
    CallState.INCOMING -> R.string.call_incoming
    CallState.CONNECTING -> R.string.call_connecting
    CallState.CONNECTED -> R.string.call_connected
    CallState.ENDED -> R.string.call_ended
}

@Composable
private fun rememberMedia(call: CallStatus): CallMedia {
    val application = LocalContext.current.latchat
    val media = remember { CallMedia(application, application.core, call.video) }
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
    Box(Modifier.fillMaxSize(), Alignment.Center) {
        val portrait = VIDEO_HEIGHT.toFloat() / VIDEO_WIDTH
        val large = Modifier.fillMaxWidth().aspectRatio(portrait)
        val corner = Modifier.align(Alignment.TopEnd).safeDrawingPadding()
        Video(large, false, media::showRemoteVideo)
        Video(corner.width(110.dp).aspectRatio(portrait), true, media::showOwnVideo)
    }
}

@Composable
private fun Video(
    modifier: Modifier,
    isOnTop: Boolean,
    onReady: (android.view.Surface) -> Unit,
) {
    AndroidView(
        factory = { context ->
            SurfaceView(context).apply {
                setZOrderMediaOverlay(isOnTop)
                if (isOnTop) holder.setFixedSize(VIDEO_WIDTH, VIDEO_HEIGHT)
                holder.addCallback(SurfaceReady(onReady))
            }
        },
        modifier = modifier,
    )
}

private class SurfaceReady(private val onReady: (android.view.Surface) -> Unit) :
    SurfaceHolder.Callback {
    override fun surfaceCreated(holder: SurfaceHolder) = onReady(holder.surface)

    override fun surfaceChanged(
        holder: SurfaceHolder,
        format: Int,
        width: Int,
        height: Int,
    ) =
        Unit

    override fun surfaceDestroyed(holder: SurfaceHolder) = Unit
}

@Composable
private fun AnswerButton(video: Boolean) {
    val answer = rememberCallAction { core, _ -> core.acceptCall() }
    FilledIconButton({ answer(video) }) {
        Icon(Icons.Default.Call, stringResource(R.string.answer))
    }
}

@Composable
private fun MuteButton(media: CallMedia) {
    var isMuted by remember { mutableStateOf(false) }
    FilledIconButton({
        isMuted = !isMuted
        media.isMuted = isMuted
    }) {
        val icon = if (isMuted) Icons.Default.MicOff else Icons.Default.Mic
        Icon(icon, stringResource(R.string.microphone))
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
