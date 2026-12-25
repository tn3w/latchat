package dev.tn3w.latchat

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.os.PersistableBundle
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.google.zxing.BarcodeFormat
import com.journeyapps.barcodescanner.BarcodeEncoder
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

private const val CODE_SIZE = 720

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BackBar(title: String, onBack: () -> Unit, actions: @Composable () -> Unit = {}) {
    TopAppBar(
        title = { Text(title) },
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
    var pasted by rememberSaveable { mutableStateOf(received.orEmpty()) }

    val join: (String) -> Unit = { invite ->
        action { core ->
            core.acceptInvite(invite)
            withContext(Dispatchers.Main) { onBack() }
        }
    }
    val scanner = rememberLauncherForActivityResult(ScanContract()) { result ->
        result.contents?.let(join)
    }
    val scan = {
        val options = ScanOptions()
            .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
            .setBeepEnabled(false)
        scanner.launch(options)
    }

    Scaffold(topBar = { BackBar(stringResource(R.string.new_chat), onBack) }) { padding ->
        Column(
            Modifier
                .padding(padding)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(24.dp),
            Arrangement.spacedBy(16.dp),
            Alignment.CenterHorizontally,
        ) {
            Text(stringResource(R.string.invite_explanation))
            val create = { action { own = it.createInvite() } }
            own?.let { InviteCode(it) } ?: Button(create) {
                Text(stringResource(R.string.invite))
            }

            HorizontalDivider()
            OutlinedButton(scan) { Text(stringResource(R.string.scan)) }
            OutlinedTextField(
                value = pasted,
                onValueChange = { pasted = it },
                label = { Text(stringResource(R.string.paste_invite)) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            Row {
                Button({ join(pasted) }, enabled = pasted.isNotBlank()) {
                    Text(stringResource(R.string.join))
                }
            }
        }
    }
}

@Composable
private fun InviteCode(invite: String) {
    val clipboard = LocalContext.current.getSystemService(ClipboardManager::class.java)
    val code = remember(invite) {
        BarcodeEncoder()
            .encodeBitmap(invite, BarcodeFormat.QR_CODE, CODE_SIZE, CODE_SIZE)
            .asImageBitmap()
    }
    Image(code, stringResource(R.string.invite), Modifier.size(280.dp))
    OutlinedButton(
        onClick = {
            val clip = ClipData.newPlainText("latchat", invite)
            clip.description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
            }
            clipboard.setPrimaryClip(clip)
        },
    ) {
        Text(stringResource(R.string.copy))
    }
}
