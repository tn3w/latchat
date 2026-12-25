package dev.tn3w.latchat

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.net.Uri
import android.provider.OpenableColumns
import android.text.format.DateUtils
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.activity.result.contract.ActivityResultContracts.GetContent
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.Call
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Save
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Conversation
import uniffi.latchat.ConversationState
import uniffi.latchat.MessageState
import uniffi.latchat.StoredMessage

private const val MAX_FILE_SIZE = 1024 * 1024
private const val MAX_PICTURE_SIDE = 2048

@Composable
fun ChatScreen(id: Long, onBack: () -> Unit, navigate: (String) -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val messages by observe(emptyList(), id) { it.messages(id) }
    val conversation by observe<Conversation?>(null, id) { core ->
        core.conversations().find { it.id == id }
    }

    DisposableEffect(id) {
        application.openConversation = id
        Notifications(application).cancelMessages(id)
        onDispose { application.openConversation = null }
    }
    LaunchedEffect(messages.size) { action { it.markRead(id) } }

    val open = conversation ?: return
    val isConnected = open.state == ConversationState.CONNECTED
    Scaffold(
        topBar = {
            BackBar(open.title(), onBack) {
                Row {
                    if (isConnected && !open.isGroup) CallButtons(id)
                    IconButton({ navigate("details/$id") }) {
                        Icon(Icons.Default.Info, null)
                    }
                }
            }
        },
        bottomBar = { if (isConnected) MessageField(id) },
    ) { padding ->
        LazyColumn(
            Modifier.fillMaxSize().padding(padding).padding(horizontal = 12.dp),
            reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            items(messages.asReversed(), { it.id }) { Bubble(it, open.isGroup) }
        }
    }
}

@Composable
private fun CallButtons(id: Long) {
    val call = rememberCallAction { core, video -> core.startCall(id, video) }
    IconButton({ call(false) }) {
        Icon(Icons.Default.Call, stringResource(R.string.voice_call))
    }
    IconButton({ call(true) }) {
        Icon(Icons.Default.Videocam, stringResource(R.string.video_call))
    }
}

@Composable
private fun MessageField(id: Long) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    var text by rememberSaveable { mutableStateOf("") }

    val picker = rememberLauncherForActivityResult(GetContent()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        action { core ->
            val file = application.readAttachment(uri)
            if (file == null) {
                application.toast(application.getString(R.string.file_too_large))
            } else {
                core.sendFile(id, file.name, file.mime, file.bytes)
            }
        }
    }

    Row(
        Modifier.fillMaxWidth().navigationBarsPadding().imePadding().padding(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton({ picker.launch("*/*") }) {
            Icon(Icons.Default.AttachFile, stringResource(R.string.attach))
        }
        OutlinedTextField(
            value = text,
            onValueChange = { text = it },
            placeholder = { Text(stringResource(R.string.message)) },
            maxLines = 5,
            modifier = Modifier.weight(1f),
        )
        IconButton(
            onClick = {
                val message = text.trim()
                text = ""
                action { it.sendText(id, message) }
            },
            enabled = text.isNotBlank(),
        ) {
            Icon(Icons.AutoMirrored.Filled.Send, stringResource(R.string.send))
        }
    }
}

@Composable
private fun Bubble(message: StoredMessage, isGroup: Boolean) {
    val isOwn = message.state != MessageState.RECEIVED
    val colors = MaterialTheme.colorScheme
    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = if (isOwn) Alignment.End else Alignment.Start,
    ) {
        Surface(
            color = if (isOwn) colors.primaryContainer else colors.surfaceVariant,
            shape = MaterialTheme.shapes.large,
        ) {
            Column(Modifier.widthIn(max = 300.dp).padding(12.dp, 8.dp)) {
                if (isGroup) {
                    message.sender?.let {
                        Text(it, style = MaterialTheme.typography.labelMedium)
                    }
                }
                if (message.mime == null) {
                    SelectionContainer { Text(message.text) }
                } else {
                    Attachment(message)
                }
                Text(describe(message), style = MaterialTheme.typography.labelSmall)
            }
        }
    }
}

@Composable
private fun describe(message: StoredMessage): String {
    val context = LocalContext.current
    val time =
        DateUtils.formatDateTime(context, message.sentAt, DateUtils.FORMAT_SHOW_TIME)
    val state = when (message.state) {
        MessageState.SENDING -> R.string.state_sending
        MessageState.SENT -> R.string.state_sent
        MessageState.DELIVERED -> R.string.state_delivered
        MessageState.RECEIVED -> return time
    }
    return "$time · ${stringResource(state)}"
}

@Composable
private fun Attachment(message: StoredMessage) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val document = CreateDocument(message.mime ?: "*/*")
    val saver = rememberLauncherForActivityResult(document) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        action { core ->
            application.contentResolver.openOutputStream(uri)?.use {
                it.write(core.file(message.id))
            }
        }
    }
    val picture by produceState<ImageBitmap?>(null, message.id) {
        if (message.mime?.startsWith("image/") != true) return@produceState
        value = withContext(Dispatchers.IO) { decode(application.core.file(message.id)) }
    }

    picture?.let { Image(it, message.text, Modifier.fillMaxWidth()) }
    Row(
        Modifier.clickable { saver.launch(message.text) },
        Arrangement.spacedBy(8.dp),
        Alignment.CenterVertically,
    ) {
        Icon(Icons.Default.Save, stringResource(R.string.save))
        Text(message.text)
    }
}

private fun decode(bytes: ByteArray): ImageBitmap? {
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
    val longest = maxOf(options.outWidth, options.outHeight)
    options.inSampleSize = longest / MAX_PICTURE_SIDE + 1
    options.inJustDecodeBounds = false
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)?.asImageBitmap()
}

private class AttachmentFile(val name: String, val mime: String, val bytes: ByteArray)

private fun Context.readAttachment(uri: Uri): AttachmentFile? {
    val mime = contentResolver.getType(uri) ?: "application/octet-stream"
    if (mime.startsWith("image/")) {
        return AttachmentFile("picture.jpg", "image/jpeg", compressPicture(uri))
    }

    val stream = contentResolver.openInputStream(uri)
    val bytes = stream?.use { it.readNBytes(MAX_FILE_SIZE + 1) }
    if (bytes == null || bytes.size > MAX_FILE_SIZE) return null
    return AttachmentFile(fileName(uri), mime, bytes)
}

private fun Context.compressPicture(uri: Uri): ByteArray {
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

private fun Context.fileName(uri: Uri): String {
    val columns = arrayOf(OpenableColumns.DISPLAY_NAME)
    val cursor = contentResolver.query(uri, columns, null, null, null)
    return cursor?.use { if (it.moveToFirst()) it.getString(0) else null } ?: "file"
}
