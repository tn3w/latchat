// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.PersistableBundle
import android.view.WindowManager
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
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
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
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import com.google.zxing.BarcodeFormat
import com.journeyapps.barcodescanner.BarcodeEncoder
import com.journeyapps.barcodescanner.CaptureActivity
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Latchat

private const val CODE_SIZE = 720

@Composable
fun InviteScreen(received: String?, onBack: () -> Unit) {
    val action = rememberAction()
    var own by remember { mutableStateOf<String?>(null) }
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
        trailingIcon = { LabelButton(button, text.isNotBlank(), submit) },
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
        keyboardActions = KeyboardActions { if (text.isNotBlank()) submit() },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
fun ScanButton(label: Int, onClick: () -> Unit) {
    OutlinedButton(onClick) {
        IconLabel(Icons.Default.QrCodeScanner, label)
    }
}

@Composable
private fun IconLabel(icon: ImageVector, label: Int) {
    Icon(icon, null, Modifier.padding(end = 8.dp))
    Text(stringResource(label))
}

class ScannerActivity : CaptureActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.protect()
        // The codes often contain secrets.
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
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
            .setCaptureActivity(ScannerActivity::class.java)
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
                    IconLabel(Icons.Default.ContentCopy, R.string.copy)
                }
            }
            Button({ context.share(text) }) {
                IconLabel(Icons.Default.Share, R.string.share)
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
    val own = arrayOf(ComponentName(this, MainActivity::class.java))
    val chooser = Intent.createChooser(send, null)
        .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, own)
    startActivity(chooser)
}
