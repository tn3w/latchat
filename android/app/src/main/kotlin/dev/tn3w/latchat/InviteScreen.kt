package dev.tn3w.latchat

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.PersistableBundle
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.google.zxing.BarcodeFormat
import com.journeyapps.barcodescanner.BarcodeEncoder
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Latchat

private const val CODE_SIZE = 720

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BackBar(title: String, onBack: () -> Unit, actions: @Composable () -> Unit = {}) {
    TopAppBar(
        title = { Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        navigationIcon = {
            IconButton(onBack) {
                Icon(
                    Icons.AutoMirrored.Filled.ArrowBack,
                    stringResource(R.string.back),
                )
            }
        },
        actions = { actions() },
    )
}

@Composable
fun InviteScreen(received: String?, onBack: () -> Unit) {
    val action = rememberAction()
    var own by rememberSaveable { mutableStateOf<String?>(null) }
    val join: suspend (Latchat, String) -> Unit = { core, invite ->
        core.acceptInvite(invite)
        withContext(Dispatchers.Main) { onBack() }
    }
    val scan = rememberScanner { invite -> action { join(it, invite) } }

    Page(stringResource(R.string.new_chat), onBack) {
        Title(R.string.invite_somebody)
        Text(stringResource(R.string.invite_explanation))
        val create = { action { own = it.createInvite() } }
        own?.let { SharedCode(it, isSecret = true) } ?: Button(create) {
            Text(stringResource(R.string.create_invite))
        }

        HorizontalDivider()
        Title(R.string.join_somebody)
        ScanButton(R.string.scan, scan)
        SubmitField(R.string.paste_invite, R.string.join, received.orEmpty(), join)
    }
}

@Composable
fun SubmitField(
    label: Int,
    button: Int,
    initial: String = "",
    onSubmit: suspend (Latchat, String) -> Unit,
) {
    val action = rememberAction()
    var text by rememberSaveable { mutableStateOf(initial) }
    val submit = {
        action { core ->
            onSubmit(core, text)
            text = ""
        }
    }

    OutlinedTextField(
        value = text,
        onValueChange = { text = it },
        label = { Text(stringResource(label)) },
        trailingIcon = {
            TextButton(submit, enabled = text.isNotBlank()) {
                Text(stringResource(button))
            }
        },
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
        keyboardActions = KeyboardActions { if (text.isNotBlank()) submit() },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
fun ScanButton(label: Int, onClick: () -> Unit) {
    OutlinedButton(onClick) {
        Icon(Icons.Default.QrCodeScanner, null, Modifier.padding(end = 8.dp))
        Text(stringResource(label))
    }
}

@Composable
fun rememberScanner(onScanned: (String) -> Unit): () -> Unit {
    val scanner = rememberLauncherForActivityResult(ScanContract()) { result ->
        result.contents?.let(onScanned)
    }
    return {
        val options = ScanOptions()
            .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
            .setBeepEnabled(false)
        scanner.launch(options)
    }
}

@Composable
fun SharedCode(text: String, isSecret: Boolean, isCopyable: Boolean = true) {
    val context = LocalContext.current
    val code = remember(text) {
        BarcodeEncoder()
            .encodeBitmap(text, BarcodeFormat.QR_CODE, CODE_SIZE, CODE_SIZE)
            .asImageBitmap()
    }
    Column(
        Modifier.fillMaxWidth(),
        Arrangement.spacedBy(12.dp),
        Alignment.CenterHorizontally,
    ) {
        Image(
            code,
            stringResource(R.string.code),
            Modifier
                .widthIn(max = 320.dp)
                .fillMaxWidth()
                .clip(MaterialTheme.shapes.large),
            contentScale = ContentScale.FillWidth,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (isCopyable) {
                OutlinedButton({ context.copy(text, isSecret) }) {
                    Icon(Icons.Default.ContentCopy, null, Modifier.padding(end = 8.dp))
                    Text(stringResource(R.string.copy))
                }
            }
            Button({ context.share(text) }) {
                Icon(Icons.Default.Share, null, Modifier.padding(end = 8.dp))
                Text(stringResource(R.string.share))
            }
        }
    }
}

private fun Context.copy(text: String, isSecret: Boolean) {
    val clip = ClipData.newPlainText("latchat", text)
    clip.description.extras = PersistableBundle().apply {
        putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, isSecret)
    }
    getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) return
    Toast.makeText(this, R.string.copied, Toast.LENGTH_SHORT).show()
}

private fun Context.share(text: String) {
    val send = Intent(Intent.ACTION_SEND)
        .setType("text/plain")
        .putExtra(Intent.EXTRA_TEXT, text)
    startActivity(Intent.createChooser(send, null))
}
