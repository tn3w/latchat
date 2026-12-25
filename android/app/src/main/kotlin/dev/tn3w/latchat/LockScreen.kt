package dev.tn3w.latchat

import android.app.Activity
import android.app.ActivityManager
import android.content.Context
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal
import android.widget.Toast
import androidx.activity.compose.LocalActivity
import androidx.annotation.RequiresApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedSecureTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import java.security.GeneralSecurityException
import javax.crypto.Cipher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private const val MIN_PASSWORD_LENGTH = 6
private val LOCK_MINUTES = listOf(0, 1, 5, 30)

@Composable
fun UnlockScreen() {
    val application = LocalContext.current.latchat
    val lock = remember { application.vault.lock }

    Column(
        Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp),
        Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
    ) {
        val title = stringResource(R.string.locked)
        Text(title, style = MaterialTheme.typography.headlineMedium)
        when (lock) {
            Lock.NONE -> LaunchedEffect(Unit) {
                withContext(Dispatchers.IO) { application.unlockWithoutPrompt() }
            }
            Lock.PASSWORD -> PasswordUnlock()
            Lock.PHONE -> PhoneUnlock()
        }
        if (lock != Lock.NONE) EraseButton()
    }
}

@Composable
private fun PasswordUnlock() {
    val application = LocalContext.current.latchat
    val scope = rememberCoroutineScope()
    val password = rememberTextFieldState()
    var isWrong by remember { mutableStateOf(false) }
    var isChecking by remember { mutableStateOf(false) }

    PasswordField(password, R.string.password, isWrong)
    Button(
        enabled = !isChecking && password.text.isNotEmpty(),
        onClick = {
            isChecking = true
            scope.launch {
                val key = withContext(Dispatchers.IO) {
                    application.vault.open("${password.text}")
                        ?.also(application::unlock)
                }
                isWrong = key == null
                isChecking = false
            }
        },
    ) {
        Text(stringResource(R.string.unlock))
    }
}

@Composable
private fun PasswordField(password: TextFieldState, label: Int, isWrong: Boolean) {
    OutlinedSecureTextField(
        state = password,
        label = { Text(stringResource(label)) },
        isError = isWrong,
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
private fun PhoneUnlock() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
    val activity = LocalActivity.current ?: return
    val vault = activity.latchat.vault
    val prompt = {
        activity.confirm({ vault.openingCipher() }) { confirmed ->
            val application = activity.latchat
            application.scope.launch { application.unlock(vault.open(confirmed)) }
        }
    }
    LaunchedEffect(Unit) { prompt() }
    Button(prompt) { Text(stringResource(R.string.unlock)) }
}

@RequiresApi(Build.VERSION_CODES.R)
private fun Activity.confirm(createCipher: () -> Cipher, onConfirmed: (Cipher) -> Unit) {
    val callback = object : BiometricPrompt.AuthenticationCallback() {
        override fun onAuthenticationSucceeded(
            result: BiometricPrompt.AuthenticationResult,
        ) {
            result.cryptoObject?.cipher?.let(onConfirmed)
        }
    }
    try {
        val cipher = BiometricPrompt.CryptoObject(createCipher())
        BiometricPrompt.Builder(this)
            .setTitle(getString(R.string.app_name))
            .setAllowedAuthenticators(
                Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL,
            )
            .build()
            .authenticate(cipher, CancellationSignal(), mainExecutor, callback)
    } catch (_: GeneralSecurityException) {
        Toast.makeText(this, R.string.phone_lock_missing, Toast.LENGTH_LONG).show()
    }
}

@Composable
fun EraseButton() {
    val context = LocalContext.current
    var isAsking by remember { mutableStateOf(false) }

    TextButton({ isAsking = true }) {
        Text(stringResource(R.string.erase), color = MaterialTheme.colorScheme.error)
    }
    if (!isAsking) return
    AlertDialog(
        onDismissRequest = { isAsking = false },
        text = { Text(stringResource(R.string.erase_question)) },
        dismissButton = {
            TextButton({ isAsking = false }) { Text(stringResource(R.string.cancel)) }
        },
        confirmButton = {
            TextButton({ context.eraseEverything() }) {
                Text(stringResource(R.string.erase))
            }
        },
    )
}

private fun Context.eraseEverything() {
    getSystemService(ActivityManager::class.java).clearApplicationUserData()
}

@Composable
fun LockSettingsScreen(onBack: () -> Unit) {
    val activity = LocalActivity.current ?: return
    val application = activity.latchat
    val vault = application.vault
    val scope = rememberCoroutineScope()
    var lock by remember { mutableStateOf(vault.lock) }
    var isChoosingPassword by remember { mutableStateOf(false) }

    val change: (() -> Unit) -> Unit = { work ->
        scope.launch {
            withContext(Dispatchers.IO) { work() }
            lock = vault.lock
            isChoosingPassword = false
        }
    }
    val choose: (Lock) -> Unit = { chosen ->
        when (chosen) {
            Lock.NONE -> change { vault.removeLock(application.key) }
            Lock.PASSWORD -> isChoosingPassword = true
            Lock.PHONE -> if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                activity.confirm({ vault.sealingCipher() }) { confirmed ->
                    change { vault.lockWithPhone(application.key, confirmed) }
                }
            }
        }
    }

    SettingsPage(R.string.app_lock, onBack) {
        Text(stringResource(R.string.app_lock_explanation))
        Choice(R.string.lock_none, lock == Lock.NONE) { choose(Lock.NONE) }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Choice(R.string.lock_phone, lock == Lock.PHONE) { choose(Lock.PHONE) }
        }
        Choice(R.string.password, lock == Lock.PASSWORD) { choose(Lock.PASSWORD) }
        if (isChoosingPassword) {
            NewPassword { change { vault.lockWithPassword(application.key, it) } }
        }
        if (lock != Lock.NONE) LockDelay(application)
    }
}

@Composable
private fun NewPassword(onChosen: (String) -> Unit) {
    val password = rememberTextFieldState()
    val repeated = rememberTextFieldState()
    PasswordField(password, R.string.new_password, isWrong = false)
    PasswordField(repeated, R.string.repeat_password, isWrong = false)
    Text(stringResource(R.string.password_warning))
    val chosen = "${password.text}"
    val isValid = chosen.length >= MIN_PASSWORD_LENGTH && chosen == "${repeated.text}"
    Button({ onChosen(chosen) }, enabled = isValid) {
        Text(stringResource(R.string.save))
    }
}

@Composable
private fun LockDelay(application: LatchatApplication) {
    var chosen by remember { mutableIntStateOf(application.lockMinutes) }
    val title = stringResource(R.string.lock_after)
    Text(title, style = MaterialTheme.typography.titleMedium)
    for (minutes in LOCK_MINUTES) {
        val label = if (minutes == 0) {
            stringResource(R.string.immediately)
        } else {
            stringResource(R.string.minutes, minutes)
        }
        Choice(label, chosen == minutes) {
            application.lockMinutes = minutes
            chosen = minutes
        }
    }
    OutlinedButton(application::close) { Text(stringResource(R.string.lock_now)) }
}

@Composable
private fun Choice(label: Int, isChosen: Boolean, onClick: () -> Unit) =
    Choice(stringResource(label), isChosen, onClick)

@Composable
fun Choice(label: String, isChosen: Boolean, onClick: () -> Unit) {
    ListItem(
        leadingContent = { RadioButton(isChosen, null) },
        modifier = Modifier.clickable(onClick = onClick),
    ) {
        Text(label)
    }
}
