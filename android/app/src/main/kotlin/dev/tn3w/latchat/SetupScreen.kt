// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.latchat.Captcha
import uniffi.latchat.LatchatException

@Composable
fun SetupScreen(onReady: () -> Unit) {
    val application = LocalContext.current.latchat
    val core = application.core
    val scope = rememberCoroutineScope()
    var name by remember { mutableStateOf("") }
    var captcha by remember { mutableStateOf<Captcha?>(null) }
    var solution by remember { mutableStateOf("") }
    var ownBridges by remember { mutableStateOf("") }
    var isWorking by remember { mutableStateOf(false) }
    val complete = rememberCompletion(onReady)
    LaunchedEffect(Unit) { name = withContext(Dispatchers.IO) { core.name() } }

    fun connect() = scope.launch {
        isWorking = true
        try {
            core.setName(name)
            val open = captcha
            captcha = when {
                ownBridges.isNotBlank() -> {
                    core.useBridges(ownBridges)
                    null
                }

                open != null -> {
                    core.solveCaptcha(open.challenge, solution)
                    null
                }

                else -> core.requestBridges()
            }
            if (captcha == null) complete()
        } catch (error: LatchatException) {
            application.toast(R.string.failed, error.message)
            captcha = null
            solution = ""
        }
        isWorking = false
    }

    CenteredPage {
        val title = stringResource(R.string.app_name)
        Text(title, style = MaterialTheme.typography.displaySmall)
        Text(stringResource(R.string.name_explanation))
        LineField(R.string.name, name) { name = it }
        OutlinedTextField(
            value = ownBridges,
            onValueChange = { ownBridges = it },
            label = { Text(stringResource(R.string.own_bridges)) },
            supportingText = { Text(stringResource(R.string.own_bridges_explanation)) },
            maxLines = 4,
            modifier = Modifier.fillMaxWidth(),
        )
        captcha?.let { CaptchaFields(it, solution) { text -> solution = text } }

        if (isWorking) {
            CircularProgressIndicator()
            Text(stringResource(R.string.setup_bridges))
        } else {
            Button(onClick = { connect() }, enabled = name.isNotBlank()) {
                Text(stringResource(R.string.connect))
            }
        }
    }
}

@Composable
private fun rememberCompletion(onReady: () -> Unit): () -> Unit {
    val context = LocalContext.current
    val finish = {
        context.requestBatteryExemption()
        onReady()
    }
    val permission = rememberLauncherForActivityResult(RequestPermission()) { finish() }
    return {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            permission.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            finish()
        }
    }
}

// There is no push service, so the connection has to survive in the background.
@SuppressLint("BatteryLife")
private fun Context.requestBatteryExemption() {
    val power = getSystemService(PowerManager::class.java)
    if (power.isIgnoringBatteryOptimizations(packageName)) return
    val action = Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS
    startActivity(Intent(action, Uri.parse("package:$packageName")))
}

@Composable
private fun CaptchaFields(
    captcha: Captcha,
    solution: String,
    onChange: (String) -> Unit,
) {
    val picture = remember(captcha) { decodeBitmap(captcha.image)?.asImageBitmap() }
    picture?.let { Image(it, stringResource(R.string.captcha), Modifier.fillMaxWidth()) }
    LineField(R.string.captcha, solution, onChange)
}
