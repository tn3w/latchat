package dev.tn3w.latchat

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.latchat.Captcha
import uniffi.latchat.LatchatException

@SuppressLint("BatteryLife")
@Composable
fun SetupScreen(onReady: () -> Unit) {
    val context = LocalContext.current
    val core = context.latchat.core
    val scope = rememberCoroutineScope()
    var name by remember { mutableStateOf("") }
    var captcha by remember { mutableStateOf<Captcha?>(null) }
    var solution by remember { mutableStateOf("") }
    var ownBridges by remember { mutableStateOf("") }
    var isWorking by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { name = withContext(Dispatchers.IO) { core.name() } }

    val finish = {
        val isExempt = context.getSystemService(PowerManager::class.java)
            .isIgnoringBatteryOptimizations(context.packageName)
        if (!isExempt) {
            val action = Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS
            val app = Uri.parse("package:${context.packageName}")
            context.startActivity(Intent(action, app))
        }
        onReady()
    }
    val permission = rememberLauncherForActivityResult(RequestPermission()) { finish() }
    val complete = {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            permission.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            finish()
        }
    }

    fun connect() = scope.launch {
        isWorking = true
        try {
            core.setName(name)
            val open = captcha
            if (ownBridges.isNotBlank()) {
                core.useBridges(ownBridges)
                captcha = null
            } else if (open != null) {
                core.solveCaptcha(open.challenge, solution)
                captcha = null
            } else {
                captcha = core.requestBridges()
            }
            if (captcha == null) complete()
        } catch (error: LatchatException) {
            context.latchat.toast(context.getString(R.string.failed, error.message))
            captcha = null
            solution = ""
        }
        isWorking = false
    }

    Column(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
    ) {
        val title = stringResource(R.string.app_name)
        Text(title, style = MaterialTheme.typography.displaySmall)
        Text(stringResource(R.string.name_explanation))
        OutlinedTextField(
            value = name,
            onValueChange = { name = it },
            label = { Text(stringResource(R.string.name)) },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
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
private fun CaptchaFields(
    captcha: Captcha,
    solution: String,
    onChange: (String) -> Unit,
) {
    val picture = remember(captcha) {
        val bitmap = BitmapFactory.decodeByteArray(captcha.image, 0, captcha.image.size)
        bitmap?.asImageBitmap()
    }
    picture?.let { Image(it, stringResource(R.string.captcha), Modifier.fillMaxWidth()) }
    OutlinedTextField(
        value = solution,
        onValueChange = onChange,
        label = { Text(stringResource(R.string.captcha)) },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
}
